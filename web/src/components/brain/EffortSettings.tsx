import { useId, useState } from 'react';
import { useIntl } from 'react-intl';
import { ChevronDown } from 'lucide-react';
import { Button, SettingsCard } from '@/components/mds';
import { RowSelect } from '@/pages/agent-form/form-rows';
import type { AgentEffort, BrainCatalog } from '@/lib/api';
import type { AvailableModel } from '@/hooks/useAvailableModels';

export interface EffortSettingsProps {
  value: AgentEffort;
  overrides: Record<string, AgentEffort>;
  primary: string;
  chain: string[];
  catalog?: BrainCatalog;
  models: AvailableModel[];
  preferred: string;
  onChange: (value: AgentEffort) => void;
  onOverridesChange: (value: Record<string, AgentEffort>) => void;
  error?: string;
}

export function EffortSettings({ value, overrides, primary, chain, catalog, models, preferred, onChange, onOverridesChange, error }: EffortSettingsProps) {
  const intl = useIntl();
  const t = (id: string) => intl.formatMessage({ id });
  const [expanded, setExpanded] = useState(false);
  const id = useId();
  const options = (saved: AgentEffort, levels: string[], follow = false) => [
    { value: '', label: t(follow ? 'brain.effort.follow' : 'brain.effort.unset') },
    ...levels.filter(level => ['low', 'medium', 'high'].includes(level)).map(level => ({ value: level, label: t(`agents.v168.effort.${level}`) })),
    ...(saved && !['low', 'medium', 'high'].includes(saved) ? [{ value: saved, label: intl.formatMessage({ id: 'brain.effort.saved' }, { value: t(`agents.v168.effort.${saved}`) }) }] : []),
    ...(saved && ['low', 'medium', 'high'].includes(saved) && !levels.includes(saved) ? [{ value: saved, label: intl.formatMessage({ id: 'brain.effort.saved' }, { value: t(`agents.v168.effort.${saved}`) }) }] : []),
  ];
  const runtimes = [...new Set([primary, ...chain])].flatMap(runtime => {
    const capability = catalog?.runtimes.find(row => row.id === runtime);
    if (!capability?.effort_levels.length) return [];
    const modelLevels = runtime === primary ? models.find(model => model.id === preferred && (!model.runtime || model.runtime === runtime))?.reasoning_levels : undefined;
    return [{ runtime, levels: modelLevels?.length ? capability.effort_levels.filter(level => modelLevels.includes(level)) : capability.effort_levels }];
  });
  return <div className="space-y-2">
    <SettingsCard>
      <RowSelect label={t('brain.effort.default')} description={t('brain.effort.help')} value={value} onChange={v => onChange(v as AgentEffort)} options={options(value, ['low', 'medium', 'high'])} />
    </SettingsCard>
    <Button type="button" variant="ghost" aria-expanded={expanded} aria-controls={id} onClick={() => setExpanded(v => !v)}>
      <ChevronDown aria-hidden="true" className={expanded ? 'rotate-180' : ''} />{t('brain.effort.perService')}
    </Button>
    {expanded && <div id={id} className="space-y-2">
      <SettingsCard>{runtimes.map(({ runtime, levels }) => <RowSelect key={runtime}
        label={intl.formatMessage({ id: 'brain.effort.label' }, { service: t(`agents.runtime.provider.${runtime}`) })}
        description={runtime === primary ? t('brain.primary') : intl.formatMessage({ id: 'brain.hop' }, { number: chain.indexOf(runtime) + 1 })}
        value={overrides[runtime] ?? ''} options={options(overrides[runtime] ?? '', levels, true)}
        onChange={v => { const next = { ...overrides }; if (v) next[runtime] = v as AgentEffort; else delete next[runtime]; onOverridesChange(next); }} />)}</SettingsCard>
      <p className="text-xs text-muted-foreground">{t(catalog ? 'brain.effort.supportedOnly' : 'brain.catalogUnavailable')}</p>
    </div>}
    {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
  </div>;
}
