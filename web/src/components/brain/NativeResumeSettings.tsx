import { useState } from 'react';
import { useIntl } from 'react-intl';
import { SettingsRow, Switch } from '@/components/mds';
import { RiskConfirmDialog } from '@/components/settings/controls/RiskConfirmDialog';
import type { NativeResumeStatus } from '@/lib/api';

export interface NativeResumeSettingsProps {
  primary: string;
  enabled: boolean;
  readOnly: boolean;
  /** `agents.inspect` native_resume. Missing means the gateway did not confirm support. */
  status?: NativeResumeStatus;
  onChange: (value: boolean) => void;
}

const REASON_COPY: Record<string, string> = {
  unsupported_runtime: 'unsupported', unguarded: 'noSandbox', protected_mode: 'protected',
  disabled: 'unavailable', explore_lane: 'unavailable', team_role: 'unavailable',
  no_thread: 'firstTurn', epoch_changed: 'restarted', seal_invalid: 'unavailable',
  failover: 'serviceChanged', history_diverged: 'conversationChanged', retry_after_failure: 'retry',
  notice_inserted: 'conversationChanged', thread_foreign_turns: 'conversationChanged',
  compressed: 'summarized', instructions_changed: 'instructionsChanged',
  permissions_changed: 'permissionsChanged', workdir_changed: 'settingsChanged',
  model_changed: 'modelChanged', cli_changed: 'settingsChanged',
};

export function NativeResumeSettings({ primary, enabled, readOnly, status, onChange }: NativeResumeSettingsProps) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `brain.resume.${key}` });
  const [confirming, setConfirming] = useState(false);
  const supportedRuntime = primary === 'codex' || primary === 'grok';
  // Prefer agents.inspect. FullAccess is `unsupported_reason: unguarded`
  // (`CapabilitiesConfig::sandbox_level()` is FullAccess only when computer_use
  // is set). A missing status cannot prove a sandbox, so the switch stays off.
  const blocked = !supportedRuntime ? 'unsupported'
    : !status || status.supported !== true ? REASON_COPY[status?.unsupported_reason ?? ''] ?? 'unavailable' : undefined;
  const stats = status?.last_7d;
  const reason = (value: string) => t(REASON_COPY[value] ?? 'settingsChanged');

  return <>
    {!supportedRuntime || readOnly ? <SettingsRow label={t('title')} description={t(blocked ?? 'help')}>
      {readOnly && <span className="text-sm text-muted-foreground">{t(enabled ? 'on' : 'off')}</span>}
    </SettingsRow> : <SettingsRow label={t('title')} description={t(blocked ?? 'help')}>
      <Switch nativeButton render={<button type="button" />} aria-label={t('title')}
        checked={enabled} disabled={!!blocked}
        onCheckedChange={value => { if (blocked || readOnly) return; if (value) setConfirming(true); else onChange(false); }} />
    </SettingsRow>}
    {readOnly && <p className="px-3 pb-2 text-xs text-muted-foreground">{t('adminOnly')}</p>}
    {supportedRuntime && <div className="space-y-2 px-3 pb-3 text-xs text-muted-foreground">
      <p>{t('risk')}</p>
      <p>{t('changes')}</p>
      {!stats ? <p>{t('statsUnavailable')}</p> : stats.turns === 0 ? <p>{t('empty')}</p> : <>
        <p>{intl.formatMessage({ id: 'brain.resume.stats' }, {
          rate: intl.formatNumber(stats.resumed / stats.turns, { style: 'percent', maximumFractionDigits: 0 }),
          resumed: stats.resumed, turns: stats.turns,
        })}</p>
        {stats.top_reasons.length > 0 && <ul aria-label={t('reasons')} className="space-y-1">
          {stats.top_reasons.slice(0, 3).map(row => <li key={row.reason}>{reason(row.reason)} · {intl.formatNumber(row.count)}</li>)}
        </ul>}
      </>}
    </div>}
    <RiskConfirmDialog open={confirming && !blocked && !readOnly} onClose={() => setConfirming(false)}
      onConfirm={() => { if (blocked || readOnly) return; setConfirming(false); onChange(true); }}
      title={t('confirmTitle')} body={<div className="space-y-3"><p>{t('risk')}</p><p>{t('changes')}</p></div>}
      acknowledgeLabel={t('acknowledge')} confirmLabel={t('enable')} auditNote={null} />
  </>;
}
