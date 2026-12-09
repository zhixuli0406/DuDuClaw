import type { ReactNode } from 'react';
import { useIntl } from 'react-intl';
import { SettingsCard, SettingsSection } from '@/components/mds';
import { RowSelect } from '@/pages/agent-form/form-rows';
import type { SelectOption } from '@/components/settings/controls';
import { NativeResumeSettings, type NativeResumeSettingsProps } from './NativeResumeSettings';
import { FallbackChainEditor, type FallbackChainEditorProps } from './FallbackChainEditor';

/** Slots keep future conversation/streaming controls independent of routing state. */
export function EngineSettingsSection({ primary, providerOptions, disabled, onPrimaryChange, fallback, nativeResume, children, footer }: {
  primary: string;
  providerOptions: SelectOption[];
  disabled: boolean;
  onPrimaryChange: (value: string) => void;
  fallback: FallbackChainEditorProps;
  nativeResume?: NativeResumeSettingsProps;
  children?: ReactNode;
  footer?: ReactNode;
}) {
  const intl = useIntl();
  const t = (id: string) => intl.formatMessage({ id });
  return <SettingsSection title={t('agentForm.brain.section.engine')} description={t('agentForm.brain.section.engine.desc')}>
    <SettingsCard><RowSelect label={t('brain.primary')} description={t('agents.runtime.provider.hint')} value={primary} disabled={disabled} onChange={onPrimaryChange} options={providerOptions} /></SettingsCard>
    <FallbackChainEditor {...fallback} />
    {nativeResume && <SettingsCard><NativeResumeSettings {...nativeResume} /></SettingsCard>}
    <SettingsCard>{children}</SettingsCard>
    {footer}
  </SettingsSection>;
}
