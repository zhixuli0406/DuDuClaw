import { formatDateTime, getCompanyTimeZone, useCompanyTimeZone, zoneLabel } from '@/lib/company-time';
import { useEffect, useState, useCallback } from 'react';
import { useIntl } from 'react-intl';
import { useAuthStore } from '@/stores/auth-store';
import { settingsRefusal } from '@/lib/settings-refusal';
import { cn } from '@/lib/utils';
import { api, type AutopilotRule, type AutopilotHistoryEntry } from '@/lib/api';
import { useUserNames } from '@/lib/use-user-names';
import { driveFolderId, type WebhookDestination, type DriveWatchList, type DriveWatchSummary, windowSummary, type ActiveWindow, ruleActionTarget } from '@/lib/autopilot-rules';
import { canCancelRun, runStateMessageId, runReasonMessageId, type AutopilotRun, describeHistoryResult, HISTORY_TONE_CLASS } from '@/lib/autopilot-history';
import { toast, formatError } from '@/lib/toast';
import {
  useErrorMessage,
  Card,
  Input,
  Button,
  Badge,
  Empty,
  ErrorState,
  Switch,
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from '@/components/mds';
import { ConfirmDialog } from '@/components/settings/controls';
import { Plus, Clock, XCircle, Workflow, Pencil } from 'lucide-react';
import { TickSourcesCard } from './TickSourcesCard';
import { AutopilotRuleDialog, type DepartmentRuleMode, useActionLabel, useTriggerLabel } from './AutopilotRuleDialog';

// ── Autopilot Tab ───────────────────────────────────────────

export function AutopilotTab({ departmentMode }: { departmentMode?: DepartmentRuleMode } = {}) {
  const errorText = useErrorMessage();
  const showError = (error: unknown) => departmentMode && error != null ? settingsRefusal(error, errorText(error)) : error;
  const intl = useIntl();
  const { nameOf } = useUserNames();
  useCompanyTimeZone();
  const [webhooks, setWebhooks] = useState<WebhookDestination[]>([]);
  const [rules, setRules] = useState<AutopilotRule[]>([]);
  const [loading, setLoading] = useState(true);
  // P05: `setRules([])` on failure made a broken fetch look like "no rules
  // configured" — the one reading a user is most likely to act on wrongly
  // (they go create a duplicate rule). Three separate error slots: the list,
  // the last row action, and the history dialog.
  const [loadError, setLoadError] = useState<unknown>(null);
  const [actionError, setActionError] = useState<unknown>(null);
  const [historyError, setHistoryError] = useState<unknown>(null);
  const [showCreate, setShowCreate] = useState(false);
  const [editRule, setEditRule] = useState<AutopilotRule | null>(null);
  const triggerLabel = useTriggerLabel();
  const actionLabel = useActionLabel();
  const [historyRuleId, setHistoryRuleId] = useState<string | null>(null);
  const [historyEntries, setHistoryEntries] = useState<AutopilotHistoryEntry[]>([]);
  const [removeTarget, setRemoveTarget] = useState<{ id: string; name: string } | null>(null);

  const fetchRules = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    setWebhooks([]);
    try {
      const result = await api.autopilot.list();
      if (!departmentMode) setWebhooks(result?.webhook_destinations ?? []);
      setRules((result?.rules ?? []).filter(rule => !departmentMode || rule.owner_department === departmentMode.department));
    } catch (e) {
      setRules([]);
      setLoadError(e);
      toast.error(intl.formatMessage({ id: 'toast.error.loadFailed' }, { message: departmentMode ? settingsRefusal(e, errorText(e)) : formatError(e) }));
    } finally {
      setLoading(false);
    }
  }, [intl, departmentMode, errorText]);

  useEffect(() => { fetchRules(); }, [fetchRules]);

  const handleToggle = useCallback(async (ruleId: string, enabled: boolean) => {
    setRules((prev) => prev.map((r) => (r.id === ruleId ? { ...r, enabled } : r)));
    setActionError(null);
    try {
      await api.autopilot.update(ruleId, { enabled });
    } catch (e) {
      setRules((prev) => prev.map((r) => (r.id === ruleId ? { ...r, enabled: !enabled } : r)));
      setActionError(e);
      toast.error(intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: departmentMode ? settingsRefusal(e, errorText(e)) : formatError(e) }));
    }
  }, [intl, departmentMode, errorText]);

  const handleRemove = useCallback(async () => {
    if (!removeTarget) return;
    setActionError(null);
    try {
      await api.autopilot.remove(removeTarget.id);
      setRules((prev) => prev.filter((r) => r.id !== removeTarget.id));
    } catch (e) {
      setActionError(e);
      toast.error(intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: departmentMode ? settingsRefusal(e, errorText(e)) : formatError(e) }));
    }
    setRemoveTarget(null);
  }, [removeTarget, intl, departmentMode, errorText]);

  const handleViewHistory = useCallback(async (ruleId: string) => {
    setHistoryRuleId(ruleId);
    setHistoryError(null);
    try {
      const result = await api.autopilot.history(ruleId);
      setHistoryEntries(result?.entries ?? []);
    } catch (e) {
      setHistoryEntries([]);
      setHistoryError(e);
      toast.error(intl.formatMessage({ id: 'toast.error.loadFailed' }, { message: departmentMode ? settingsRefusal(e, errorText(e)) : formatError(e) }));
    }
  }, [intl, departmentMode, errorText]);

  return (
    <div className="space-y-6">
      {!departmentMode && <TickSourcesCard />}
      {!departmentMode && <DriveWatchesCard />}

      <div className="flex items-center justify-between gap-2">
        <p className="text-sm text-muted-foreground">
          {intl.formatMessage({ id: 'autopilot.subtitle' })}
          {!loading && !loadError && <span className="mt-1 block">{intl.formatMessage({ id: 'autopilot.ruleCounts' }, { total: rules.length, enabled: rules.filter(rule => rule.enabled).length, disabled: rules.filter(rule => !rule.enabled).length })}</span>}
        </p>
        <Button variant="brand" size="sm" onClick={() => setShowCreate(true)}>
          <Plus />
          {intl.formatMessage({ id: departmentMode ? 'routines.departmentRules.create' : 'autopilot.create' })}
        </Button>
      </div>

      {actionError != null && (
        <ErrorState
          variant="inline"
          error={showError(actionError)}
          description={departmentMode ? settingsRefusal(actionError, errorText(actionError)) : undefined}
          title={intl.formatMessage({ id: 'errorState.manage.actionFailed' })}
          onRetry={() => { setActionError(null); void fetchRules(); }}
          retryLabel={intl.formatMessage({ id: 'errorState.manage.reload' })}
        />
      )}

      {loading ? (
        <p className="py-12 text-center text-sm text-muted-foreground">
          {intl.formatMessage({ id: 'common.loading' })}
        </p>
      ) : loadError != null ? (
        <ErrorState
          error={showError(loadError)}
          title={intl.formatMessage({ id: 'errorState.manage.loadFailed' })}
          description={departmentMode ? settingsRefusal(loadError, errorText(loadError)) : intl.formatMessage({ id: 'errorState.manage.notEmptyHint' })}
          onRetry={() => void fetchRules()}
        />
      ) : rules.length === 0 ? (
        <Empty
          icon={Workflow}
          variant="dashed"
          title={intl.formatMessage({ id: 'autopilot.empty' })}
        />
      ) : (
        <div className="space-y-3">
          <p className="text-xs text-muted-foreground">{intl.formatMessage({ id: 'companyTime.displayZone' }, { zone: zoneLabel(getCompanyTimeZone()) })}</p>
          {rules.map((rule) => (
            <Card key={rule.id} className="gap-3 p-4 sm:p-5">
              <div className="flex flex-col gap-2 sm:flex-row sm:items-start sm:justify-between">
                <div className="flex min-w-0 items-start gap-3 sm:flex-1">
                  <Switch
                    checked={rule.enabled}
                    onCheckedChange={(v) => handleToggle(rule.id, Boolean(v))}
                    aria-label={rule.name}
                    className="mt-1 shrink-0"
                  />
                  <div className="min-w-0 flex-1">
                    <h4 className="break-words font-medium text-foreground">{rule.name}</h4>
                    <div className="mt-1 flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
                      <Badge variant="secondary">
                        {triggerLabel(rule.trigger_event)}
                      </Badge>
                      <span aria-hidden>→</span>
                      <Badge variant="outline">
                        {rule.action?.type === 'steps' && Array.isArray(rule.action.steps)
                          ? intl.formatMessage({ id: 'autopilot.steps.count' }, { count: rule.action.steps.length })
                          : actionLabel(rule.action?.type ?? '')}
                      </Badge>
                      {rule.active_window != null && <Badge variant="outline">{windowSummary(rule.active_window as ActiveWindow, id => intl.formatMessage({ id }), getCompanyTimeZone())}</Badge>}
                      {rule.created_by_user_id == null && <Badge variant="secondary">{intl.formatMessage({ id: 'autopilot.provenance.legacy' })}</Badge>}
                      {rule.owner_department && <Badge variant="outline">{intl.formatMessage({ id: 'autopilot.ownerDepartment' }, { department: rule.owner_department })}</Badge>}
                      {rule.creator_access_lost === true && <Badge className="text-destructive">{intl.formatMessage({ id: 'autopilot.provenance.accessLost' })}</Badge>}
                      {ruleActionTarget(rule.action) && (
                        <span className="text-muted-foreground">({ruleActionTarget(rule.action)})</span>
                      )}
                    </div>
                    {(rule.created_by_user_id != null || rule.updated_by_user_id != null) && (
                      <p className="mt-1 text-xs text-muted-foreground">{intl.formatMessage({ id: 'autopilot.provenance.names' }, {
                        creator: nameOf(rule.created_by_user_id), updater: nameOf(rule.updated_by_user_id),
                      })}</p>
                    )}
                  </div>
                </div>
                <div className="flex shrink-0 items-center gap-1 self-end sm:self-auto">
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    onClick={() => setEditRule(rule)}
                    title={intl.formatMessage({ id: 'autopilot.edit' })}
                    aria-label={intl.formatMessage({ id: 'autopilot.edit' })}
                  >
                    <Pencil />
                  </Button>
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    onClick={() => handleViewHistory(rule.id)}
                    title={intl.formatMessage({ id: 'autopilot.history' })}
                    aria-label={intl.formatMessage({ id: 'autopilot.history' })}
                  >
                    <Clock />
                  </Button>
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    aria-label={intl.formatMessage({ id: 'autopilot.remove' })}
                    onClick={() => setRemoveTarget({ id: rule.id, name: rule.name })}
                    className="text-muted-foreground hover:text-destructive"
                  >
                    <XCircle />
                  </Button>
                </div>
              </div>

              <div className="flex items-center gap-4 text-xs text-muted-foreground">
                <span>{intl.formatMessage({ id: 'autopilot.triggerCount' }, { count: rule.trigger_count })}</span>
                {rule.last_triggered_at && (
                  <span>
                    {intl.formatMessage({ id: 'autopilot.lastTriggered' })}: {formatDateTime(rule.last_triggered_at, { locale: intl.locale })}
                  </span>
                )}
              </div>
              <RuleRuns rule={rule} />
            </Card>
          ))}
        </div>
      )}

      {/* Create / Edit Rule Dialog */}
      {showCreate && (
        <AutopilotRuleDialog
          webhooks={webhooks}
          departmentMode={departmentMode}
          onClose={() => setShowCreate(false)}
          onSaved={() => { setShowCreate(false); fetchRules(); }}
        />
      )}
      {editRule && (
        <AutopilotRuleDialog
          webhooks={webhooks}
          departmentMode={departmentMode}
          rule={editRule}
          onClose={() => setEditRule(null)}
          onSaved={() => { setEditRule(null); fetchRules(); }}
        />
      )}

      {/* History Dialog */}
      {historyRuleId && (
        <AutopilotHistoryDialog
          entries={historyEntries}
          refusal={departmentMode && historyError != null ? settingsRefusal(historyError, errorText(historyError)) : undefined}
          error={showError(historyError)}
          onRetry={() => void handleViewHistory(historyRuleId)}
          onClose={() => { setHistoryRuleId(null); setHistoryError(null); }}
        />
      )}

      {/* Remove Confirmation */}
      <ConfirmDialog
        open={!!removeTarget}
        onClose={() => setRemoveTarget(null)}
        onConfirm={handleRemove}
        title={intl.formatMessage({ id: 'autopilot.remove' })}
        message={removeTarget ? intl.formatMessage({ id: 'autopilot.remove.confirm' }, { name: removeTarget.name }) : ''}
        confirmLabel={intl.formatMessage({ id: 'autopilot.remove' })}
      />
    </div>
  );
}

/** One history status: a label for every known status, the raw value (in a
 *  neutral tone) for one a newer gateway may write. */
export function HistoryResultBadge({ result }: { result: unknown }) {
  const intl = useIntl();
  const shown = describeHistoryResult(result);
  const label =
    shown.messageId && Object.hasOwn(intl.messages, shown.messageId)
      ? intl.formatMessage({ id: shown.messageId })
      : shown.raw;
  return (
    <Badge className={cn(HISTORY_TONE_CLASS[shown.tone])} data-tone={shown.tone}>
      {label}
    </Badge>
  );
}

function AutopilotHistoryDialog({
  entries,
  refusal,
  error,
  onRetry,
  onClose,
}: {
  entries: ReadonlyArray<AutopilotHistoryEntry>;
  refusal?: string;
  /** Set when the history fetch failed — never rendered as "no history". */
  error?: unknown;
  onRetry?: () => void;
  onClose: () => void;
}) {
  const intl = useIntl();
  useCompanyTimeZone();
  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{intl.formatMessage({ id: 'autopilot.history' })}{' '}{intl.formatMessage({ id: 'companyTime.zoneSuffix' }, { zone: zoneLabel(getCompanyTimeZone()) })}</DialogTitle>
        </DialogHeader>
        <div className="max-h-[400px] space-y-2 overflow-y-auto">
          {error != null ? (
            <ErrorState
              error={error}
              title={intl.formatMessage({ id: 'errorState.manage.loadFailed' })}
              description={refusal ?? intl.formatMessage({ id: 'errorState.manage.notEmptyHint' })}
              onRetry={onRetry}
            />
          ) : entries.length === 0 ? (
            <p className="py-8 text-center text-sm text-muted-foreground">
              {intl.formatMessage({ id: 'autopilot.history.empty' })}
            </p>
          ) : (
            entries.map((entry) => (
              <div
                key={entry.id}
                className="flex items-center justify-between rounded-lg border border-surface-border px-4 py-3"
              >
                <div>
                  <span className="text-sm text-foreground">
                    {formatDateTime(entry.triggered_at, { locale: intl.locale })}
                  </span>
                  {entry.details && (
                    <p className="mt-0.5 text-xs text-muted-foreground">{entry.details}</p>
                  )}
                </div>
                <HistoryResultBadge result={entry.result} />
              </div>
            ))
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}


function RuleRuns({ rule }: { rule: AutopilotRule }) {
  const intl = useIntl();
  const user = useAuthStore(s => s.user);
  const admin = !user || user.role === 'admin';
  const errorText = useErrorMessage();
  const t = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);
  const actionLabel = useActionLabel();
  const [open, setOpen] = useState(false);
  const [runs, setRuns] = useState<AutopilotRun[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [cancelTarget, setCancelTarget] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [cancelError, setCancelError] = useState(false);
  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try { setRuns((await api.autopilot.runs.list(rule.id, 20)).runs); }
    catch (e) { setError(e); }
    finally { setLoading(false); }
  }, [rule.id]);
  useEffect(() => { if (open) void load(); }, [open, load]);
  const cancel = async () => {
    if (!cancelTarget || cancelling) return;
    setCancelling(true);
    setCancelError(false);
    try {
      await api.autopilot.runs.cancel(cancelTarget);
      setCancelTarget(null);
      await load();
    } catch { setCancelError(true); }
    finally { setCancelling(false); }
  };
  const actions = rule.action.type === 'steps' && Array.isArray(rule.action.steps) ? rule.action.steps as Array<{ type: string; minutes?: number }> : [rule.action];
  return <div className="space-y-2 border-t border-surface-border pt-2">
    <Button variant="ghost" size="sm" aria-expanded={open} onClick={() => setOpen(value => !value)}>{t('autopilot.runs.title')}</Button>
    {open && <div className="space-y-3">
      <Button variant="outline" size="sm" onClick={() => void load()} disabled={loading}>{t('autopilot.runs.refresh')}</Button>
      {loading ? <p role="status" className="text-sm text-muted-foreground">{t('common.loading')}</p> : error != null ? <div role="alert" className="text-sm text-destructive">{admin ? t('autopilot.runs.loadFailed') : settingsRefusal(error, errorText(error))}</div> : runs.length === 0 ? <p className="text-sm text-muted-foreground">{t('autopilot.runs.empty')}</p> : runs.map(run => <div key={run.run_id} className="space-y-2 rounded-md border border-surface-border p-3 text-sm">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <time>{formatDateTime(run.created_at, { locale: intl.locale })}</time>
          <Badge variant="secondary">{t(runStateMessageId(run.state))}</Badge>
        </div>
        {(run.outcome || run.detail) && <p>{t(runReasonMessageId(run.outcome === 'completed' ? 'completed' : run.detail && runReasonMessageId(run.detail) !== 'autopilot.runs.reason.unknown' ? run.detail : run.outcome ?? run.detail!))}</p>}
        <ol className="space-y-1">{run.steps.map(step => {
          const action = actions[step.step_index];
          const minutes = action?.type === 'wait' && typeof action.minutes === 'number' ? action.minutes : undefined;
          return <li key={step.step_index} className="flex flex-wrap gap-x-3 gap-y-1">
            <span>{step.step_index + 1}</span>
            <span>{step.step_type === 'wait' && minutes !== undefined ? t('autopilot.runs.waitMinutes', { minutes }) : ['delegate', 'notify', 'run_skill', 'wait', 'webhook'].includes(step.step_type) ? actionLabel(step.step_type) : t('autopilot.runs.step')}</span>
            <span>{t(step.detail ? runReasonMessageId(step.detail) : runStateMessageId(step.state))}</span>
            {step.step_type === 'wait' && step.step_index === run.step_index && run.state === 'waiting' && run.next_at && <span>{t('autopilot.runs.resume', { time: formatDateTime(run.next_at, { locale: intl.locale, hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }) })}</span>}
          </li>;
        })}</ol>
        {admin && canCancelRun(run.state) && <Button variant="outline" size="sm" onClick={() => { setCancelTarget(run.run_id); setCancelError(false); }}>{t('autopilot.runs.cancel')}</Button>}
      </div>)}
    </div>}
    <ConfirmDialog open={cancelTarget != null} onClose={() => { if (!cancelling) setCancelTarget(null); }} onConfirm={() => void cancel()} busy={cancelling} title={t('autopilot.runs.cancel')} message={t('autopilot.runs.cancelConfirm')} confirmLabel={t('autopilot.runs.cancel')}>
      {cancelError && <p role="alert" className="text-sm text-destructive">{t('autopilot.runs.cancelFailed')}</p>}
    </ConfirmDialog>
  </div>;
}


/** Company watch details are visible only to administrators. */
export function DriveWatchesCard() {
  const role = useAuthStore(state => state.user?.role);
  const canRead = role === 'admin';
  const canWrite = role === 'admin';
  const intl = useIntl();
  const t = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);
  const [data, setData] = useState<DriveWatchList | null>(null);
  const [loadError, setLoadError] = useState<unknown>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [folder, setFolder] = useState('');
  const [remove, setRemove] = useState<DriveWatchSummary | null>(null);
  const load = useCallback(async () => {
    if (!canRead) return;
    setLoading(true);
    setLoadError(null);
    try {
      const result = await api.driveWatch.list();
      if (!result || !Array.isArray(result.watches) || !Number.isFinite(result.limit) || result.limit <= 0) {
        throw new Error('Invalid drive watch list');
      }
      setData(result);
    }
    catch (error) { setLoadError(error); }
    finally { setLoading(false); }
  }, [canRead]);
  useEffect(() => { void load(); }, [load]);
  const reason = (code: string) => {
    const key = `autopilot.drive.error.${code}`;
    return intl.messages[key] ? t(key) : t('autopilot.drive.error.unavailable');
  };
  const act = async (operation: () => Promise<unknown>) => {
    if (!canWrite || busy) return;
    setBusy(true);
    setActionError(null);
    try { await operation(); await load(); }
    catch (error) {
      const message = typeof error === 'string' ? error : error instanceof Error ? error.message : '';
      const code = /^drive_watch\.([a-z_]+)$/.exec(message)?.[1];
      setActionError(code ? reason(code) : t('autopilot.drive.actionFailed'));
    } finally { setBusy(false); }
  };
  if (!canRead) return role === 'manager' ? <Card className="space-y-2 p-4">
    <h3 className="font-medium">{t('autopilot.drive.title')}</h3>
    <p className="text-sm text-muted-foreground">{t('autopilot.drive.readOnly')}</p>
  </Card> : null;
  return <Card className="space-y-4 p-4">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h3 className="font-medium">{t('autopilot.drive.title')}</h3>
      <Button size="sm" variant="ghost" disabled={loading || busy} onClick={() => void load()}>{t('autopilot.drive.refresh')}</Button>
    </div>
    <p className="text-sm text-muted-foreground">{t('autopilot.drive.companyHint')}</p>
    {loading && <p role="status" className="text-sm">{t('common.loading')}</p>}
    {loadError != null && <p role="alert" className="text-sm text-destructive">{t('autopilot.drive.loadFailed')}</p>}
    {actionError && <p role="alert" className="text-sm text-destructive">{actionError}</p>}
    {data?.connection_error && <p role="alert" className="text-sm text-destructive">{reason(data.connection_error)}</p>}
    {data && <>
      {!data.watches.length && <p className="text-sm text-muted-foreground">{t('autopilot.drive.empty')}</p>}
      <ul className="space-y-3">{data.watches.map(watch => <li key={watch.id} className="flex flex-col gap-3 rounded-lg border border-surface-border p-3 sm:flex-row sm:items-center sm:justify-between">
        <div className="min-w-0 space-y-1">
          <p className="break-words font-medium">{watch.folder_name || watch.folder_id}</p>
          <Badge variant="secondary">{t(`autopilot.drive.${watch.state === 'paused' ? 'paused' : watch.backoff_secs > 0 ? 'retrying' : 'active'}`)}</Badge>
          <p className="text-xs text-muted-foreground">{t('autopilot.drive.lastOk', { time: watch.last_ok ? formatDateTime(watch.last_ok, { locale: intl.locale }) : t('autopilot.drive.never') })}</p>
          {watch.last_error && <p className="break-words text-sm text-destructive">{watch.error_code ? reason(watch.error_code) : watch.last_error}</p>}
          {watch.state === 'active' && watch.backoff_secs > 0 && <p className="text-xs text-muted-foreground">{t('autopilot.drive.retryAt', { time: formatDateTime(watch.next_poll_at * 1000, { locale: intl.locale }) })}</p>}
        </div>
        {canWrite && <div className="flex shrink-0 gap-2">
          {watch.state === 'paused' && <Button size="sm" variant="outline" disabled={busy || loading} onClick={() => void act(() => api.driveWatch.resume(watch.id))}>{t('autopilot.drive.resume')}</Button>}
          <Button size="sm" variant="ghost" disabled={busy || loading} onClick={() => setRemove(watch)}>{t('autopilot.drive.remove')}</Button>
        </div>}
      </li>)}</ul>
      {data.watches.length >= data.limit && <p className="text-sm text-muted-foreground">{t('autopilot.drive.limit', { limit: data.limit })}</p>}
      {canWrite && <form className="flex flex-col gap-2 sm:flex-row" onSubmit={event => {
        event.preventDefault();
        const folderId = driveFolderId(folder);
        if (!folderId) { setActionError(t('autopilot.drive.invalidFolder')); return; }
        void act(async () => { await api.driveWatch.add(folderId); setFolder(''); });
      }}>
        <Input aria-label={t('autopilot.drive.folderInput')} placeholder={t('autopilot.drive.folderInput')} value={folder} onChange={event => setFolder(event.target.value)} disabled={busy} />
        <Button type="submit" size="sm" variant="outline" disabled={busy || loading || loadError != null || data.watches.length >= data.limit || !folder.trim()}>{t('autopilot.drive.add')}</Button>
      </form>}
    </>}
    {remove && <ConfirmDialog open title={t('autopilot.drive.remove')} message={t('autopilot.drive.removeConfirm', { name: remove.folder_name || remove.folder_id })}
      onConfirm={() => { const id = remove.id; setRemove(null); void act(() => api.driveWatch.remove(id)); }} onClose={() => setRemove(null)} />}
  </Card>;
}
