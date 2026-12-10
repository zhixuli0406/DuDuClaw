import type { ComponentProps } from 'react';
import { useIntl } from 'react-intl';
import { SettingsCard, SettingsSection } from '@/components/mds';
import { ModelSelect } from '@/components/shared/ModelSelect';
import { SubscriptionRiskNote } from '@/components/SubscriptionRiskDisclosure';
import { FieldBlock, RowSelect } from '@/pages/agent-form/form-rows';
import type { SelectOption } from '@/components/settings/controls';
import { EffortSettings, type EffortSettingsProps } from './EffortSettings';

interface Props {
  readOnly?: boolean;
  error?: string;
  preferred: string;
  fallback: string;
  apiMode: string;
  apiModeOptions: SelectOption[];
  onPreferredChange: (value: string) => void;
  onFallbackChange: (value: string) => void;
  onApiModeChange: (value: string) => void;
  modelPicker: Omit<ComponentProps<typeof ModelSelect>, 'value' | 'onChange' | 'ariaLabel'>;
  effort: EffortSettingsProps;
}

export function ModelSettingsSection(props: Props) {
  const intl = useIntl();
  const t = (id: string) => intl.formatMessage({ id });
  return <SettingsSection title={t('agentForm.brain.section.model')} description={t('agentForm.brain.section.model.desc')}>
    {props.readOnly && <p className="text-sm text-muted-foreground">{t('model.cap.companyReadOnly')}</p>}
    <FieldBlock label={t('agents.edit.preferredModel')} description={t('agents.edit.preferredModel.help')}>
      <ModelSelect {...props.modelPicker} value={props.preferred} onChange={props.onPreferredChange} ariaLabel={t('agents.edit.preferredModel')} />
    </FieldBlock>
    <FieldBlock label={t('agents.edit.fallbackModel')} description={t('brain.fallbackModel.help')}>
      <ModelSelect {...props.modelPicker} value={props.fallback} onChange={props.onFallbackChange} ariaLabel={t('agents.edit.fallbackModel')} />
    </FieldBlock>
    {props.error && <p role="alert" className="text-sm text-destructive">{props.error}</p>}
    <SettingsCard><RowSelect label={t('agents.edit.apiMode')} description={<><span>{t('agents.edit.apiMode.help')}</span>{props.apiMode === 'cli' && <SubscriptionRiskNote className="mt-1" />}</>} value={props.apiMode} onChange={props.onApiModeChange} options={props.apiModeOptions} /></SettingsCard>
    <EffortSettings {...props.effort} />
  </SettingsSection>;
}
