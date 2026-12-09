import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import type { TeamCreationResult as Result } from '@/lib/team-creation';

const reasons = new Set(['creation_failed', 'binding_failed', 'template_changed', 'seat_limit', 'journal_failed', 'creation_interrupted', 'cleanup_failed']);

/** Final results only: the gateway does not stream creation progress. */
export function TeamCreationResult({ result }: { result: Result }) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, number>) => intl.formatMessage({ id: `teamCreation.${key}` }, values);
  const steps = result.steps ?? [];
  if (!steps.length) return null;
  const pending = steps.filter((step) => step.status === 'cleanup_pending').length;
  const created = steps.some((step) => step.status === 'created');
  const complete = result.success && steps.every((step) => step.status === 'created');
  return (
    <section className="space-y-3 text-sm" aria-label={t('title')}>
      <p role="status" className="font-medium">{t(complete ? 'success' : pending ? 'pending' : created ? 'incomplete' : 'removed')}</p>
      <ol className="divide-y divide-border" aria-label={t('steps')}>
        {steps.map((step, index) => (
          <li key={`${index}-${step.agent}`} className="space-y-1 py-3 break-words">
            {step.status === 'created'
              ? <Link className="text-brand underline underline-offset-4" to={`/agents/${encodeURIComponent(step.agent)}`}>{step.agent}</Link>
              : <span>{step.agent}</span>}
            <p>{t(`status.${step.status}`)}</p>
            {(step.status === 'failed' || step.status === 'cleanup_pending') && (
              <p className="text-muted-foreground">{t(`reason.${reasons.has(step.error_code ?? '') ? step.error_code : 'unknown'}`)}</p>
            )}
          </li>
        ))}
      </ol>
      {pending > 0 && <p>{t('cleanupHelp', { count: pending })} <Link className="text-brand underline underline-offset-4" to="/agents">{t('openAgents')}</Link></p>}
    </section>
  );
}
