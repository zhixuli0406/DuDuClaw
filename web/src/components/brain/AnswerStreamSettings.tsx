import { useIntl } from 'react-intl';
import { SettingsCard } from '@/components/mds';
import { RowSelect } from '@/pages/agent-form/form-rows';

export function AnswerStreamSettings({ value, companyEnabled, onChange, error }: {
  value: boolean;
  companyEnabled?: boolean;
  onChange: (value: boolean) => void;
  error?: string;
}) {
  const intl = useIntl();
  const t = (name: string) => intl.formatMessage({ id: `brain.streamReply.${name}` });
  return <SettingsCard>
    <RowSelect label={t('label')} value={value ? 'follow' : 'off'}
      onChange={next => onChange(next === 'follow')}
      description={<>
        <span>{t('help')}</span>
        {companyEnabled === false && <span className="mt-1 block text-warning">{t('companyOff')}</span>}
        {companyEnabled === undefined && <span className="mt-1 block">{t('companyUnknown')}</span>}
        {error && <span role="alert" className="mt-1 block text-destructive">{error}</span>}
      </>}
      options={[{ value: 'follow', label: t('follow') }, { value: 'off', label: t('off') }]} />
  </SettingsCard>;
}
