import { BackgroundJobFailures } from '@/components/settings/BackgroundJobFailures';
import { useCallback, useEffect, useState, useRef } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { useTourStore } from '@/stores/tour-store';
import { api } from '@/lib/api';
import { toast, formatError } from '@/lib/toast';
import {
  Button,
  Input,
  ErrorState,
  SettingsSection,
  SettingsCard,
  SettingsRow,
  SettingsSaveState,
} from '@/components/mds';
import { type SelectOption } from '@/components/settings/controls';
import { RowSelect, RowSwitch, RowText } from '@/pages/agent-form/form-rows';
import { SettingRow } from './shared';
import { changedPayload, parseTomlSubset, tomlBool, tomlStr, type FlatValues } from '@/lib/config-toml';
import { isValidApprovalUrl, isValidPublicUrl } from '@/lib/dashboard-base';
import { supportedTimeZones, useCompanyTimeStore } from '@/lib/company-time';
import { useRestartRequiredStore } from '@/stores/restart-required-store';

export function GeneralTab() {
  const intl = useIntl();
  const { status } = useSystemStore();
  const startTour = useTourStore((s) => s.start);
  const isAdmin = useAuthStore((s) => s.user?.role === 'admin');
  const [defaultLanguage, setDefaultLanguage] = useState('');
  const [companyTimezone, setCompanyTimezone] = useState('');
  const [storedCompanyTimezone, setStoredCompanyTimezone] = useState('');
  const [companyTimezoneSource, setCompanyTimezoneSource] = useState('');
  const [timeZones] = useState(supportedTimeZones);
  const companyTimezoneValue = companyTimezone.trim();
  const companyTimezoneValid = !companyTimezoneValue
    || typeof Intl.supportedValuesOf !== 'function' || timeZones.includes(companyTimezoneValue);
  let storedTimezoneInvalid = false;
  if (storedCompanyTimezone) {
    try { new Intl.DateTimeFormat('en', { timeZone: storedCompanyTimezone }); }
    catch { storedTimezoneInvalid = true; }
  }
  let editedTimezoneInvalid = false;
  if (companyTimezoneValue) {
    try { new Intl.DateTimeFormat('en', { timeZone: companyTimezoneValue }); }
    catch { editedTimezoneInvalid = true; }
  }
  const [memoryLanguage, setMemoryLanguage] = useState('auto');
  // RM-129: `[dashboard] public_url` — the externally reachable dashboard
  // address (sub-path included) used for OAuth callbacks and return links.
  const [publicUrl, setPublicUrl] = useState('');
  const [approvalUrl, setApprovalUrl] = useState('');
  const [taskEntries, setTaskEntries] = useState(false);
  const [ownChannelHistory, setOwnChannelHistory] = useState(true);
  const [persistProcess, setPersistProcess] = useState(true);
  const [streamReply, setStreamReply] = useState(false);
  const [streamReplyInvalid, setStreamReplyInvalid] = useState(false);
  const [taskWriteback, setTaskWriteback] = useState(true);
  const [legacyEmployeeTasks, setLegacyEmployeeTasks] = useState(false);
  const publicUrlValid = isValidPublicUrl(publicUrl);
  const approvalUrlValid = isValidApprovalUrl(approvalUrl);
  // Login/boot autostart — applied immediately via system.autostart.set (it is
  // an OS-level registration, not a config.toml field, so it bypasses Save).
  // null = unsupported platform or status not loaded yet → row hidden.
  const [autostart, setAutostart] = useState<boolean | null>(null);
  const [autostartBusy, setAutostartBusy] = useState(false);
  const [saving, setSaving] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loaded, setLoaded] = useState(false);
  const [saved, setSaved] = useState(false);
  // P05: a failed load used to leave the form showing its hard-coded defaults —
  // indistinguishable from "the gateway really is set to info/priority". Both
  // failure paths now leave a persistent, retryable notice on the page.
  const [loadError, setLoadError] = useState<unknown>(null);
  const configDisabled = loading || !loaded || loadError != null;
  const [saveError, setSaveError] = useState<unknown>(null);
  const savedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => { if (savedTimerRef.current) clearTimeout(savedTimerRef.current); }, []);
  // v1.68: loaded values — a save sends only what changed, so an untouched
  // boot-only log level does not raise a "restart required" notice.
  const initialRef = useRef<FlatValues>({});

  const load = useCallback(() => {
    setLoading(true);
    setLoadError(null);
    api.system.config().then((res) => {
      const raw = (res as Record<string, unknown>)?.config;
      if (typeof raw !== 'string') throw new Error(intl.formatMessage({ id: 'errorState.manage.loadFailed' }));
      if (typeof raw === 'string') {
        // v1.68: read each key from its own section (the old unanchored
        // regexes could pick up `level` / `strategy` from another table).
        const tables = parseTomlSubset(raw);
        const language = tomlStr(tables, 'general', 'default_language', '');
        const timezone = tomlStr(tables, 'general', 'company_timezone', '');
        setCompanyTimezone(timezone);
        setStoredCompanyTimezone(timezone);
        setCompanyTimezoneSource(tomlStr(tables, 'general', 'company_timezone_source', ''));
        const publicUrlValue = tomlStr(tables, 'dashboard', 'public_url', '');
        const approvalUrlValue = tomlStr(tables, 'approval', 'external_url', '');
        const taskEntriesValue = tomlBool(tables, 'dashboard', 'task_entries', false);
        const legacyEmployeeTasksValue = tomlBool(tables, 'dashboard', 'employee_tasks', false);
        const ownChannelHistoryValue = tomlBool(tables, 'people', 'own_channel_history', true);
        const persistProcessValue = tomlBool(tables, 'thinking', 'persist', true);
        const taskWritebackValue = tomlBool(tables, 'dashboard', 'task_webchat_writeback', true);
        const streamValue = tables.webchat?.stream_reply;
        const streamInvalid = streamValue !== undefined && typeof streamValue !== 'boolean';
        const streamReplyValue = streamValue === undefined || streamValue === true;
        setStreamReplyInvalid(streamInvalid);
        setStreamReply(streamReplyValue && !streamInvalid);
        setTaskEntries(taskEntriesValue);
        setLegacyEmployeeTasks(legacyEmployeeTasksValue);
        setOwnChannelHistory(ownChannelHistoryValue);
        setPersistProcess(persistProcessValue);
        setTaskWriteback(taskWritebackValue);
        const memoryLanguageValue = tomlStr(tables, 'memory', 'language', 'auto');
        setMemoryLanguage(memoryLanguageValue);
        setDefaultLanguage(language);
        setPublicUrl(publicUrlValue);
        setApprovalUrl(approvalUrlValue);
        setLoaded(true);
        initialRef.current = {
          company_timezone: timezone, 'memory.language': memoryLanguageValue, default_language: language,
          'approval.external_url': approvalUrlValue,
          'dashboard.public_url': publicUrlValue, 'dashboard.task_entries': taskEntriesValue,
          'people.own_channel_history': ownChannelHistoryValue, 'thinking.persist': persistProcessValue,
          'dashboard.task_webchat_writeback': taskWritebackValue,
          ...(!streamInvalid ? { 'webchat.stream_reply': streamReplyValue } : {}),
        };
      }
    }).catch((e) => {
      console.warn("[api]", e);
      setLoadError(e);
      toast.error(intl.formatMessage({ id: 'toast.error.loadFailed' }, { message: formatError(e) }));
    }).finally(() => setLoading(false));
    // Best-effort: non-admin sessions / older gateways just keep the row hidden.
    api.system.autostartStatus().then((s) => {
      if (s.supported) setAutostart(s.enabled);
    }).catch(() => {});
  }, [intl]);

  // Load current config on mount
  useEffect(() => { load(); }, [load]);

  const handleAutostartToggle = async (next: boolean) => {
    setAutostartBusy(true);
    const prev = autostart;
    setAutostart(next);
    try {
      const s = await api.system.autostartSet(next);
      setAutostart(s.enabled);
      toast.success(intl.formatMessage({
        id: next ? 'settings.general.autostart.enabled' : 'settings.general.autostart.disabled',
      }));
    } catch (e) {
      console.warn('[api]', e);
      setAutostart(prev);
      toast.error(intl.formatMessage({ id: 'toast.error.saveFailed' }, { message: formatError(e) }));
    } finally {
      setAutostartBusy(false);
    }
  };

  const handleSave = async (confirmTimezone = false) => {
    if (configDisabled || saving) return;
    const current: FlatValues = {
      default_language: defaultLanguage,
      'memory.language': memoryLanguage,
      ...(isAdmin ? {
        'dashboard.public_url': publicUrl.trim(),
        'approval.external_url': approvalUrl,
        company_timezone: companyTimezoneValue,
        'dashboard.task_entries': taskEntries,
        'people.own_channel_history': ownChannelHistory,
        'thinking.persist': persistProcess,
        ...(!streamReplyInvalid ? { 'webchat.stream_reply': streamReply } : {}),
        'dashboard.task_webchat_writeback': taskWriteback,
      } : {}),
    };
    if (isAdmin && !publicUrlValid) {
      toast.error(intl.formatMessage({ id: 'settings.general.publicUrl.invalid' }));
      return;
    }
    if (isAdmin && !approvalUrlValid) {
      toast.error(intl.formatMessage({ id: 'settings.general.approvalUrl.invalid' }));
      return;
    }
    const loadedCurrent = Object.fromEntries(Object.entries(current).filter(([key]) => Object.hasOwn(initialRef.current, key)));
    const payload = changedPayload(initialRef.current, loadedCurrent);
    if (isAdmin && confirmTimezone) payload.company_timezone = companyTimezoneValue;
    if ('company_timezone' in payload && !companyTimezoneValid) {
      toast.error(intl.formatMessage({ id: 'settings.general.companyTimezone.invalidInput' }));
      return;
    }
    if (Object.keys(payload).length === 0) {
      toast.info(intl.formatMessage({ id: 'settings.noChanges' }));
      return;
    }
    setSaving(true);
    setSaved(false);
    setSaveError(null);
    try {
      const res = await api.system.updateConfig(payload);
      initialRef.current = { ...initialRef.current, ...current };
      if ('company_timezone' in payload) {
        setCompanyTimezone(companyTimezoneValue);
        setStoredCompanyTimezone(companyTimezoneValue);
        setCompanyTimezoneSource('');
        await useCompanyTimeStore.getState().load();
      }
      const restart = res?.restart_required ?? [];
      if (restart.length > 0) useRestartRequiredStore.getState().add(restart);
      setSaved(true);
      savedTimerRef.current = setTimeout(() => setSaved(false), 2000);
    } catch (e) {
      console.warn("[api]", e);
      setStreamReply(initialRef.current['webchat.stream_reply'] === true);
      setTaskEntries(initialRef.current['dashboard.task_entries'] as boolean);
      setOwnChannelHistory(initialRef.current['people.own_channel_history'] as boolean);
      setPersistProcess(initialRef.current['thinking.persist'] as boolean);
      setTaskWriteback(initialRef.current['dashboard.task_webchat_writeback'] as boolean);
      setSaveError(e);
      toast.error(intl.formatMessage({ id: 'toast.error.saveFailed' }, { message: formatError(e) }));
    } finally {
      setSaving(false);
    }
  };

  // Empty string = "follow the user's input language" (pre-existing
  // behaviour, unchanged). Non-empty pins a global default reply language.
  const languageOptions: SelectOption[] = ['', 'zh-TW', 'zh-CN', 'en', 'ja-JP'].map((code) => ({
    value: code,
    label: intl.formatMessage({
      id: code === '' ? 'settings.general.defaultLanguage.followInput' : `settings.general.defaultLanguage.${code}`,
    }),
    raw: code,
  }));

  return (
    <div className="space-y-8">
      {isAdmin && <BackgroundJobFailures />}
      {loadError != null && (
        <ErrorState
          variant="inline"
          error={loadError}
          title={intl.formatMessage({ id: 'errorState.manage.loadFailed' })}
          onRetry={load}
        />
      )}

      <SettingsSection>
          <SettingsCard>
          <SettingRow
            label={intl.formatMessage({ id: 'settings.general.gatewayAddress' })}
            value={status?.gateway_address ?? '0.0.0.0:3100'}
          />
          <SettingRow label={intl.formatMessage({ id: 'settings.general.version' })} value={status?.version ?? '-'} />
          <SettingRow
            label={intl.formatMessage({ id: 'settings.general.uptime' })}
            value={status?.uptime_seconds ? formatUptime(status.uptime_seconds) : '-'}
          />
        </SettingsCard>
      </SettingsSection>

      <SettingsSection>
        <SettingsCard>
          {/* Editable: default reply language */}
          <RowSelect
            label={intl.formatMessage({ id: 'settings.general.defaultLanguage' })}
            description={intl.formatMessage({ id: 'settings.general.defaultLanguage.help' })}
            disabled={configDisabled || saving}
            value={defaultLanguage}
            onChange={setDefaultLanguage}
            options={languageOptions}
          />
          <SettingsRow
            label={<label htmlFor="company-timezone">{intl.formatMessage({ id: 'settings.general.companyTimezone.label' })}</label>}
            tier="text"
            description={
              <div id="company-timezone-notice" className="space-y-1">
                {!companyTimezoneValue && (
                  <span className="block">{intl.formatMessage({ id: 'settings.general.companyTimezone.unset' })}</span>
                )}
                {storedTimezoneInvalid && companyTimezoneValue === storedCompanyTimezone && (
                  <span className="block" role="alert">{intl.formatMessage({ id: 'settings.general.companyTimezone.invalidStored' })}</span>
                )}
                {!(storedTimezoneInvalid && companyTimezoneValue === storedCompanyTimezone) && (!companyTimezoneValid || editedTimezoneInvalid) && (
                  <span className="block" role="alert">{intl.formatMessage({ id: 'settings.general.companyTimezone.invalidInput' })}</span>
                )}
                {companyTimezoneSource === 'detected_at_upgrade' && (
                  <div className="flex flex-wrap items-center gap-2">
                    <span>{intl.formatMessage({ id: 'settings.general.companyTimezone.detected' })}</span>
                    {isAdmin && (
                      <Button variant="outline" size="sm" disabled={saving || configDisabled} onClick={() => void handleSave(true)}>
                        {intl.formatMessage({ id: 'settings.general.companyTimezone.confirm' })}
                      </Button>
                    )}
                  </div>
                )}
              </div>
            }
          >
            <div className="flex items-center gap-2">
              <Input
                id="company-timezone"
                list="company-timezones"
                aria-describedby="company-timezone-notice"
                aria-invalid={!companyTimezoneValid || storedTimezoneInvalid}
                value={companyTimezone}
                onChange={(e) => setCompanyTimezone(e.target.value)}
                placeholder={intl.formatMessage({ id: 'settings.general.companyTimezone.placeholder' })}
                disabled={!isAdmin || configDisabled || saving}
                autoComplete="off"
              />
              <datalist id="company-timezones">
                {timeZones.map((zone) => <option key={zone} value={zone} />)}
              </datalist>
              <Button variant="outline" size="sm" disabled={!isAdmin || configDisabled || saving || !companyTimezone} onClick={() => setCompanyTimezone('')}>
                {intl.formatMessage({ id: 'settings.general.companyTimezone.clear' })}
              </Button>
            </div>
          </SettingsRow>
          <RowSelect
            disabled={!isAdmin || configDisabled}
            label={intl.formatMessage({ id: 'settings.general.memoryLanguage' })}
            description={intl.formatMessage({ id: 'settings.general.memoryLanguage.help' })}
            value={memoryLanguage}
            onChange={setMemoryLanguage}
            options={['auto', 'zh-TW', 'zh-CN', 'en', 'ja-JP'].map((code) => ({
              value: code,
              label: intl.formatMessage({ id: code === 'auto' ? 'settings.general.memoryLanguage.auto' : `settings.general.defaultLanguage.${code}` }),
              raw: code,
            }))}
          />
          {/* RM-129: dashboard public URL (admin only; validated again by the gateway) */}
          {isAdmin && (
            <>
              <RowSwitch
                label={intl.formatMessage({ id: 'settings.general.taskEntries' })}
                description={intl.formatMessage({ id: 'settings.general.taskEntries.help' })}
                disabled={configDisabled || saving}
                checked={taskEntries}
                onChange={setTaskEntries}
              />
              {legacyEmployeeTasks && (
                <div className="px-4 py-3 text-sm text-amber-800 dark:text-amber-200" role="status">
                  {intl.formatMessage({ id: 'settings.general.taskEntries.deprecated' })}
                </div>
              )}
              <RowSwitch
                label={intl.formatMessage({ id: 'settings.general.ownChannelHistory' })}
                description={intl.formatMessage({ id: 'settings.general.ownChannelHistory.help' })}
                disabled={configDisabled || saving}
                checked={ownChannelHistory}
                onChange={setOwnChannelHistory}
              />
              {ownChannelHistory && (
                <div className="px-4 py-3 text-sm text-amber-800 dark:text-amber-200" role="status">
                  {intl.formatMessage({ id: 'settings.general.ownChannelHistory.risk' })}
                </div>
              )}
              <RowSwitch
                label={intl.formatMessage({ id: 'settings.general.streamReply' })}
                description={<>
                  {intl.formatMessage({ id: 'settings.general.streamReply.help' })}
                  {(loadError != null || streamReplyInvalid) && <span role={streamReplyInvalid ? "alert" : undefined} className="mt-1 block text-destructive">{intl.formatMessage({ id: 'settings.general.streamReply.unavailable' })}</span>}
                </>}
                disabled={configDisabled || saving || streamReplyInvalid}
                checked={!configDisabled && streamReply}
                onChange={setStreamReply}
              />
              <RowSwitch
                label={intl.formatMessage({ id: 'settings.general.persistProcess' })}
                description={intl.formatMessage({ id: 'settings.general.persistProcess.help' })}
                disabled={configDisabled || saving}
                checked={persistProcess}
                onChange={setPersistProcess}
              />
              <RowSwitch
                label={intl.formatMessage({ id: 'settings.general.taskWriteback' })}
                description={intl.formatMessage({ id: 'settings.general.taskWriteback.help' })}
                disabled={configDisabled || saving}
                checked={taskWriteback}
                onChange={setTaskWriteback}
              />
            </>
          )}
          {isAdmin && (
            <fieldset disabled={configDisabled || saving} className="min-w-0">
              <RowText
                label={intl.formatMessage({ id: 'settings.general.publicUrl' })}
                description={
                  <>
                    {intl.formatMessage({ id: 'settings.general.publicUrl.help' })}
                    {!publicUrlValid && (
                      <span role="alert" className="mt-1 block text-red-600 dark:text-red-400">
                        {intl.formatMessage({ id: 'settings.general.publicUrl.invalid' })}
                      </span>
                    )}
                  </>
                }
                value={publicUrl}
                onChange={setPublicUrl}
                placeholder="https://example.com/agents/"
                autoComplete="off"
              />
              <SettingsRow
                tier="text"
                label={<label htmlFor="approval-external-url">{intl.formatMessage({ id: 'settings.general.approvalUrl.label' })}</label>}
                description={
                  <div id="approval-external-url-help">
                    {intl.formatMessage({ id: 'settings.general.approvalUrl.help' })}
                    {!approvalUrlValid && (
                      <span role="alert" className="mt-1 block text-red-600 dark:text-red-400">
                        {intl.formatMessage({ id: 'settings.general.approvalUrl.invalid' })}
                      </span>
                    )}
                  </div>
                }
              >
                <Input
                  id="approval-external-url"
                  aria-describedby="approval-external-url-help"
                  aria-invalid={!approvalUrlValid}
                  value={approvalUrl}
                  onChange={(event) => setApprovalUrl(event.target.value)}
                  placeholder="https://workbench.example.com/review"
                  autoComplete="off"
                />
              </SettingsRow>
            </fieldset>
          )}
          {/* Login/boot autostart — hidden when unsupported or not admin */}
          {autostart !== null && (
            <RowSwitch
              label={intl.formatMessage({ id: 'settings.general.autostart' })}
              description={intl.formatMessage({ id: 'settings.general.autostart.help' })}
              disabled={configDisabled || autostartBusy}
              checked={autostart}
              onChange={(v) => { if (!autostartBusy) void handleAutostartToggle(v); }}
            />
          )}
          {/* Replay the guided tour */}
          <SettingsRow label={intl.formatMessage({ id: 'settings.general.replayTour' })}>
            <Button variant="outline" size="sm" onClick={() => startTour()}>
              {intl.formatMessage({ id: 'settings.general.replayTour.button' })}
            </Button>
          </SettingsRow>
        </SettingsCard>
      </SettingsSection>

      {isAdmin && (
        <div className="flex flex-wrap gap-4 text-sm">
          <Link className="text-primary underline underline-offset-4" to="/app/system/settings/advanced#rotation">
            {intl.formatMessage({ id: 'settings.general.rotationStrategy' })}
          </Link>
          <Link className="text-primary underline underline-offset-4" to="/app/system/settings/advanced#logging">
            {intl.formatMessage({ id: 'settings.general.logLevel' })}
          </Link>
        </div>
      )}

      {/* Save — a failed write stays on screen next to the button that caused
          it, while policy switches return to their loaded values. */}
      {saveError != null && (
        <ErrorState
          variant="inline"
          error={saveError}
          title={intl.formatMessage({ id: 'errorState.manage.saveFailed' })}
          description={intl.formatMessage({ id: 'errorState.manage.saveFailedHint' })}
          onRetry={() => void handleSave()}
        />
      )}
      <div className="flex items-center justify-end gap-3">
        <SettingsSaveState
          status={saving ? 'saving' : saved ? 'saved' : 'idle'}
          savingLabel={intl.formatMessage({ id: 'common.saving' })}
          savedLabel={intl.formatMessage({ id: 'settings.general.saved' })}
        />
        <Button variant="brand" size="sm" onClick={() => void handleSave()} disabled={saving || configDisabled}>
          {saving ? intl.formatMessage({ id: 'common.saving' }) : intl.formatMessage({ id: 'common.save' })}
        </Button>
      </div>
    </div>
  );
}

function formatUptime(seconds: number): string {
  const days = Math.floor(seconds / 86400);
  const hours = Math.floor((seconds % 86400) / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  if (days > 0) return `${days}d ${hours}h ${minutes}m`;
  if (hours > 0) return `${hours}h ${minutes}m`;
  return `${minutes}m`;
}
